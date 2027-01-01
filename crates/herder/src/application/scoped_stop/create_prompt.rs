//! Compose one fresh native create and a separately deduplicated prompt delivery.
use crate::{
    application::{
        scoped_stop::{
            create_recovery::RecoveredCreate, BoundedFreshRootCreate, BoundedNativeHandoff,
            GateError, ScopeGenerationIssuer, ScopedAuthority,
        },
        target::{deliver_scoped, CreateRequest, DeliverRequest, SessionRefIssuer},
    },
    auth::identity::{Action, Caller, ConnectionIdentity, Grant, PrincipalId, PrivateResource},
    domain::{
        adapter::{NativeReceipt, NativeSessionReader, SendCommand, SendMode, SendPayload},
        address::{InstanceRef, SessionRef},
    },
    error::{stored_browser_send_diagnostic, Diagnostic, Effect, Retry},
};
use sha2::{Digest, Sha256};
mod decide;
mod outcome;
pub use outcome::CreatePromptOutcome;
/// A separately trusted policy may issue only an exact session write grant.
/// Create lineage alone is never an authorization grant.
pub trait FreshSessionGrantPolicy {
    fn session_write_grant(
        &self,
        principal: &PrincipalId,
        instance: &InstanceRef,
        session: &SessionRef,
    ) -> Result<Option<Grant>, ()>;
    /// Optional independent permission for reading the created session/task.
    fn session_read_grant(
        &self,
        _principal: &PrincipalId,
        _instance: &InstanceRef,
        _session: &SessionRef,
    ) -> Result<Option<Grant>, ()> {
        Ok(None)
    }

    /// Read projections may already hold a validated authority read transaction.
    /// Policies backed by that same store should not acquire a nested reader.
    fn session_read_grant_in_snapshot(
        &self,
        principal: &PrincipalId,
        instance: &InstanceRef,
        session: &SessionRef,
        _snapshot: &rusqlite::Connection,
    ) -> Result<Option<Grant>, ()> {
        self.session_read_grant(principal, instance, session)
    }

    fn session_write_grant_in_snapshot(
        &self,
        principal: &PrincipalId,
        instance: &InstanceRef,
        session: &SessionRef,
        _snapshot: &rusqlite::Connection,
    ) -> Result<Option<Grant>, ()> {
        self.session_write_grant(principal, instance, session)
    }
}
/// Use existing server policy grants without deriving new authorization.
pub struct NoAdditionalGrant;
impl FreshSessionGrantPolicy for NoAdditionalGrant {
    fn session_write_grant(
        &self,
        _: &PrincipalId,
        _: &InstanceRef,
        _: &SessionRef,
    ) -> Result<Option<Grant>, ()> {
        Ok(None)
    }
}
fn grant_diagnostic(code: &'static str) -> Diagnostic {
    Diagnostic {
        code,
        reason: None,
        field: Some("session_ref"),
        received: None,
        expected: Some(vec![
            "obtain an exact session write grant from trusted policy",
        ]),
        fix: None,
        effect: Effect::None,
        retry: Retry::SafeSameKey,
        receipt_ref: None,
        diagnostic_ref: None,
    }
}

pub(super) fn delivery_identifiers(
    principal: &PrincipalId,
    instance: &InstanceRef,
    key: &str,
) -> Result<(String, String, String), GateError> {
    let digest = Sha256::digest(
        serde_json::to_vec(&("create-prompt-v1", &principal.0, instance, key))
            .map_err(|_| GateError::Invalid)?,
    );
    let suffix = digest
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    Ok((
        format!("create-prompt:{suffix}"),
        format!("create-prompt-intent:{suffix}"),
        format!("create-prompt-task:{suffix}"),
    ))
}

/// A recovered root may still have no prompt intent. Bind that later effect to
/// its original create key while holding the actual native handoff gate.
pub(super) fn migration_origin_key(
    c: &rusqlite::Connection,
    b: &crate::application::reconcile::ReceiptBinding<'_>,
) -> Result<Option<String>, GateError> {
    if !b.request_key.starts_with("create-prompt:") {
        return Ok(None);
    }
    let target = serde_json::to_string(&b.address.instance).map_err(|_| GateError::Invalid)?;
    let mut query=c.prepare("SELECT request_key,native_receipt FROM intents WHERE principal=?1 AND target=?2 AND native_receipt IS NOT NULL AND json_extract(native_receipt,'$.session_ref')=?3")
        .map_err(|_|GateError::Store)?;
    let rows = query
        .query_map(rusqlite::params![b.principal, target, b.target_ref], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })
        .map_err(|_| GateError::Store)?;
    let mut original = None;
    for row in rows {
        let (key, raw) = row.map_err(|_| GateError::Store)?;
        let receipt: serde_json::Value =
            serde_json::from_str(&raw).map_err(|_| GateError::Store)?;
        let derived =
            delivery_identifiers(&PrincipalId(b.principal.into()), &b.address.instance, &key)?.0;
        if derived != b.request_key {
            continue;
        }
        if original.is_some()
            || receipt["session_ref"] != b.target_ref
            || receipt["request_key"] != key
            || receipt["native_session_id"] != b.address.native_session_id
            || receipt["instance"]
                != serde_json::to_value(&b.address.instance).map_err(|_| GateError::Invalid)?
        {
            return Err(GateError::Invalid);
        }
        original = Some(key);
    }
    original.map(Some).ok_or(GateError::Unavailable)
}

/// The request and exact grants are supplied by trusted application policy.
/// Root creation leaves prompt delivery to a separate durable key. That key is
/// derived from the principal, exact instance, and original create key.
pub async fn create_with_prompt<'a, C, I, G, N, D, P>(
    authority: &ScopedAuthority,
    identity: &ConnectionIdentity,
    grants: &[Grant],
    creator: &C,
    issuer: &I,
    generations: &G,
    reader: &N,
    delivery: &D,
    policy: &P,
    request: CreateRequest<'a, impl Into<SendPayload<'a>>>,
) -> Result<CreatePromptOutcome, GateError>
where
    C: BoundedFreshRootCreate,
    I: SessionRefIssuer,
    G: ScopeGenerationIssuer,
    N: NativeSessionReader,
    D: BoundedNativeHandoff,
    P: FreshSessionGrantPolicy,
{
    create_with_options(
        authority,
        identity,
        grants,
        creator,
        issuer,
        generations,
        reader,
        delivery,
        policy,
        request,
        &super::CodexCreateOptions::default(),
        false,
        None,
    )
    .await
}

pub(super) async fn create_with_options<'a, C, I, G, N, D, P>(
    authority: &ScopedAuthority,
    identity: &ConnectionIdentity,
    grants: &[Grant],
    creator: &C,
    issuer: &I,
    generations: &G,
    reader: &N,
    delivery: &D,
    policy: &P,
    request: CreateRequest<'a, impl Into<SendPayload<'a>>>,
    options: &super::CodexCreateOptions,
    callback_disabled: bool,
    // The sender named by create. It is the parent when the caller itself is
    // not a bound session; attribution only, never a grant.
    explicit_parent: Option<&crate::mcp::catalog::DeliveryPeer>,
) -> Result<CreatePromptOutcome, GateError>
where
    C: BoundedFreshRootCreate,
    I: SessionRefIssuer,
    G: ScopeGenerationIssuer,
    N: NativeSessionReader,
    D: BoundedNativeHandoff,
    P: FreshSessionGrantPolicy,
{
    let Caller::Principal(principal) = identity.caller() else {
        return Err(GateError::Invalid);
    };
    let instance = creator.instance();
    let request = request.into_payload_request();
    let payload = request.specification;
    let delivery_mode = creator.initial_delivery_mode();
    if !decide::valid_initial_delivery_mode(delivery_mode) {
        return Err(GateError::Invalid);
    }
    let (delivery_key, intent_id, task_id) =
        delivery_identifiers(&principal.id, instance, request.request_key)?;
    // Recovery is read-only and is allowed even when a global hold prevents
    // new create. Only an absent record may enter the native create path.
    let recovered = authority.recover_create_with_options(
        identity,
        grants,
        instance,
        request.request_key,
        payload,
        options,
    )?;
    let replay = decide::is_replay(&recovered);
    let session = match decide::recovered_create(recovered) {
        decide::RecoveryDecision::Created(session) => session,
        decide::RecoveryDecision::DefinitelyNotSent(diagnostic) => {
            return Ok(super::create_recovery::not_sent_outcome(
                diagnostic.as_deref(),
            ));
        }
        decide::RecoveryDecision::Pending => return Ok(CreatePromptOutcome::CreatePending),
        decide::RecoveryDecision::Unknown => return Ok(CreatePromptOutcome::CreateUnknown),
        decide::RecoveryDecision::Conflict => return Ok(CreatePromptOutcome::Conflict),
        decide::RecoveryDecision::Missing => {
            delivery.check_attachment_support(payload)?;
            let mut parent_grants = grants.to_vec();
            if let Some(parent) = &options.parent {
                let parent = SessionRef(parent.clone());
                parent_grants.extend(
                    policy
                        .session_write_grant(&principal.id, instance, &parent)
                        .map_err(|_| GateError::Invalid)?,
                );
                parent_grants.extend(
                    policy
                        .session_read_grant(&principal.id, instance, &parent)
                        .map_err(|_| GateError::Invalid)?,
                );
            }
            let create = match authority.create_bound_root(
                identity,
                &parent_grants,
                creator,
                issuer,
                generations,
                &request,
                options,
            ) {
                Err(GateError::IdempotencyConflict) => return Ok(CreatePromptOutcome::Conflict),
                result => result?,
            };
            match decide::native_create(create) {
                decide::NativeCreateDecision::Created(session) => {
                    let caller = authority.caller_session().cloned();
                    let _ = authority.record_attribution(
                        &session.0,
                        caller.as_ref(),
                        explicit_parent,
                        Some(super::attribution::LABEL_CREATE_API),
                        callback_disabled,
                    );
                    session
                }
                decide::NativeCreateDecision::DefinitelyNotSent(reason) => {
                    return Ok(CreatePromptOutcome::CreateDefinitelyNotSent {
                        reason: Some(reason),
                    });
                }
                decide::NativeCreateDecision::Unknown => {
                    return Ok(CreatePromptOutcome::CreateUnknown)
                }
                decide::NativeCreateDecision::Existing => match authority
                    .recover_create_with_options(
                        identity,
                        grants,
                        instance,
                        request.request_key,
                        payload,
                        options,
                    )? {
                    recovered => match decide::recovered_create(recovered) {
                        decide::RecoveryDecision::Created(session) => session,
                        decide::RecoveryDecision::DefinitelyNotSent(diagnostic) => {
                            return Ok(super::create_recovery::not_sent_outcome(
                                diagnostic.as_deref(),
                            ));
                        }
                        decide::RecoveryDecision::Pending => {
                            return Ok(CreatePromptOutcome::CreatePending)
                        }
                        decide::RecoveryDecision::Conflict => {
                            return Ok(CreatePromptOutcome::Conflict)
                        }
                        decide::RecoveryDecision::Unknown | decide::RecoveryDecision::Missing => {
                            return Ok(CreatePromptOutcome::CreateUnknown);
                        }
                    },
                },
            }
        }
    };
    let new_grant = policy.session_write_grant(&principal.id, instance, &session);
    let mut effective_grants = grants.to_vec();
    if let Ok(Some(grant)) = &new_grant
        && decide::exact_session_write_grant(grant, &principal.id, &session)
    {
        effective_grants.push(grant.clone());
    }
    let identity_authorized = new_grant.is_ok()
        && identity
            .authorize(
                &effective_grants,
                &PrivateResource::Session(session.clone()),
                Action::Write,
            )
            .is_ok();
    if decide::session_write_authorization_failed(new_grant.is_ok(), identity_authorized) {
        // A prior attempt under the same key may already have reached native;
        // never turn that uncertainty into a fresh no-effect claim.
        let exists = (|| -> Result<bool, GateError> {
            let writer = authority.read_snapshot()?;
            writer.connection().query_row("SELECT EXISTS(SELECT 1 FROM intents WHERE principal=?1 AND target=?2 AND request_key=?3)",rusqlite::params![principal.id.0,session.0,delivery_key],|r|r.get(0)).map_err(|_|GateError::Store)
        })();
        return Ok(
            match decide::authorization_failure(new_grant.is_err(), exists.map_err(|_| ())) {
                Some(decide::AuthorizationFailure::PolicyUnavailable) => {
                    CreatePromptOutcome::DeliveryNotSent {
                        session,
                        diagnostic: grant_diagnostic("session_policy_unavailable"),
                    }
                }
                Some(decide::AuthorizationFailure::GrantRequired) => {
                    CreatePromptOutcome::DeliveryNotSent {
                        session,
                        diagnostic: grant_diagnostic("session_write_grant_required"),
                    }
                }
                None => CreatePromptOutcome::DeliveryUnknownOrBlocked { session },
            },
        );
    }
    // A child is opened by the first prompt itself. Recover that receipt even on
    // the first call so a crash cannot turn the prompt into another delivery.
    if decide::child_prompt_path(options.parent.is_some()) {
        return match decide::child_recovery(authority.recover_create_with_options(
            identity,
            grants,
            instance,
            request.request_key,
            payload,
            options,
        )?) {
            decide::ChildRecoveryDecision::Admitted { native_id, address } => {
                Ok(CreatePromptOutcome::Admitted {
                    session,
                    receipt: NativeReceipt {
                        target: address,
                        native_id,
                    },
                    recovered: replay,
                })
            }
            decide::ChildRecoveryDecision::Unknown => Ok(CreatePromptOutcome::CreateUnknown),
        };
    }
    // A repeated composite request must recover its exact durable delivery
    // receipt, not submit again or erase known admission into UNKNOWN.
    let previous = (|| -> Result<Option<CreatePromptOutcome>, GateError> {
        use crate::application::reconcile::{
            dispatch_payload_binding, load_native_receipt, ReceiptBinding, StoredReceipt,
        };
        use crate::domain::adapter::DispatchPlan;
        use rusqlite::OptionalExtension;
        let (address, _) =
            authority.resolve_session(identity, &effective_grants, &session, instance)?;
        let expected = dispatch_payload_binding(
            &DispatchPlan {
                target: address.clone(),
                mode: delivery_mode,
                expected_turn: None,
            },
            payload,
        );
        let writer = authority.read_snapshot()?;
        let row:Option<(String,String,String,Option<String>,String,Option<String>)> = writer.connection().query_row(
            "SELECT i.intent_id,i.payload_hash,i.state,i.native_receipt,t.status,t.result_json FROM intents i JOIN tasks t ON t.task_id=i.task_id WHERE i.principal=?1 AND i.target=?2 AND i.request_key=?3",
            rusqlite::params![principal.id.0,session.0,delivery_key],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?))
        ).optional().map_err(|_|GateError::Store)?;
        let Some((prior_intent, hash, state, raw_receipt, task_status, raw_diagnostic)) = row
        else {
            return Ok(None);
        };
        // A pinned owner may report Start for first-input admission and Queue
        // after the session exists. Both identify the same already-receipted
        // first prompt; never turn that capability drift into a second send.
        let mode_drift_match = decide::first_prompt_mode_drift_matches(
            dispatch_payload_binding(
                &DispatchPlan {
                    target: address.clone(),
                    mode: SendMode::Start,
                    expected_turn: None,
                },
                payload,
            ) == hash,
            dispatch_payload_binding(
                &DispatchPlan {
                    target: address.clone(),
                    mode: SendMode::Queue,
                    expected_turn: None,
                },
                payload,
            ) == hash,
        );
        if decide::payload_binding_conflicts(
            hash == expected,
            decide::mode_drift_is_compatible(&state, raw_receipt.is_some(), mode_drift_match),
        ) {
            return Ok(Some(CreatePromptOutcome::Conflict));
        }
        if decide::rejected_state_has_no_receipt(&state, raw_receipt.is_some()) {
            let value = raw_diagnostic
                .as_deref()
                .and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok())
                .unwrap_or(serde_json::Value::Null);
            match decide::rejected_delivery(task_status == "completed", &value) {
                decide::RejectedDelivery::StoppedBeforeHandoff => {
                    return Ok(Some(CreatePromptOutcome::StoppedBeforeHandoff {
                        session: session.clone(),
                    }));
                }
                decide::RejectedDelivery::DefinitelyNotSent => {
                    return Ok(Some(CreatePromptOutcome::DeliveryDefinitelyNotSent {
                        session: session.clone(),
                        reason: crate::error::recovered_delivery_reason(&value),
                    }));
                }
                decide::RejectedDelivery::Other => {}
            }
        }
        if decide::completed_turn_failure(&state, task_status == "completed")
            && let Some(diagnostic) = super::turn_failed::stored(raw_diagnostic.as_deref())
        {
            return Ok(Some(CreatePromptOutcome::DeliveryTurnFailed {
                session: session.clone(),
                diagnostic,
            }));
        }
        if decide::previous_state(&state) == decide::PreviousState::AdmittedOrConfirmed {
            let binding = ReceiptBinding {
                intent_id: &prior_intent,
                principal: &principal.id.0,
                target_ref: &session.0,
                request_key: &delivery_key,
                address: &address,
            };
            if let StoredReceipt::Found(receipt) =
                load_native_receipt(writer.connection(), &binding).map_err(|_| GateError::Store)?
            {
                return Ok(Some(CreatePromptOutcome::Admitted {
                    session: session.clone(),
                    receipt,
                    recovered: true,
                }));
            }
        }
        if decide::browser_unknown_without_receipt(&state, raw_receipt.is_some())
            && let Some(diagnostic) = stored_browser_send_diagnostic(
                raw_diagnostic.as_deref(),
                task_status == "completed",
            )
        {
            return Ok(Some(CreatePromptOutcome::DeliveryBrowserOutcomeUnknown {
                session: session.clone(),
                diagnostic,
            }));
        }
        Ok(Some(CreatePromptOutcome::DeliveryUnknownOrBlocked {
            session: session.clone(),
        }))
    })();
    let ask = |outcome: CreatePromptOutcome| {
        use crate::application::human_request::{binding_question, Scope, Store};
        let try_question = || {
            let session = decide::binding_question_session(&outcome)?;
            let (address, generation) = authority
                .resolve_session(identity, &effective_grants, session, instance)
                .ok()?;
            let candidate = reader.chatgpt_binding(&address, &delivery_key, None)?;
            if !decide::needs_binding_question(
                true,
                crate::application::human_request::binding_needs_owner(&candidate),
            ) {
                return None;
            }
            let scope = Scope {
                principal: principal.id.0.clone(),
                generation,
                instance: instance.instance_id.clone(),
                session_ref: session.0.clone(),
                native_session_id: address.native_session_id,
            };
            let store = Store::open(&authority.db.with_extension("human-requests.sqlite")).ok()?;
            let question = binding_question(&candidate, &delivery_key)?;
            let record = store
                .create(
                    &scope,
                    &format!("binding:{}", question.incident_ref.as_deref()?),
                    &question,
                )
                .ok()?;
            Some(CreatePromptOutcome::BindingQuestion {
                session: session.clone(),
                question: serde_json::json!({"request_id":record.request_id,"question":record.question.question,"status":record.status}),
            })
        };
        try_question().unwrap_or(outcome)
    };
    match previous {
        Ok(Some(outcome)) => return Ok(ask(outcome)),
        Err(_) => return Ok(CreatePromptOutcome::DeliveryUnknownOrBlocked { session }),
        Ok(None) => (),
    }
    let result = deliver_scoped(
        authority,
        instance,
        identity,
        &effective_grants,
        reader,
        delivery,
        None,
        DeliverRequest {
            session: &session,
            intent_id: &intent_id,
            task_id: &task_id,
            request_key: &delivery_key,
            message: payload,
            sender: None,
            command: SendCommand {
                mode: delivery_mode,
            },
            now: request.now,
            retain_until: request.retain_until,
        },
    )
    .await;
    Ok(ask(decide::dispatch_outcome(session, result)))
}
