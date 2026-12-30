//! Compose one fresh native create and a separately deduplicated prompt delivery.
use crate::{
    application::{
        reconcile::DurableDispatch,
        scoped_stop::{
            BoundedFreshRootCreate, BoundedNativeHandoff, GateError, ScopeGenerationIssuer,
            ScopedAuthority, create_recovery::RecoveredCreate,
        },
        target::{CreateRequest, CreateResult, DeliverRequest, SessionRefIssuer, deliver_scoped},
    },
    auth::identity::{Action, Caller, ConnectionIdentity, Grant, PrincipalId, PrivateResource},
    domain::{
        adapter::{
            BrowserSendDiagnostic, NativeReceipt, NativeSessionReader, SendCommand, SendMode,
            SendPayload,
        },
        address::{InstanceRef, SessionRef},
    },
    error::{Diagnostic, Effect, Retry, stored_browser_send_diagnostic},
};
use sha2::{Digest, Sha256};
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CreatePromptOutcome {
    CreateUnknown,
    /// `reason` is the adapter's caller-facing reason. A repeated request reads it back from
    /// the durable rejection.
    CreateDefinitelyNotSent {
        reason: Option<String>,
    },
    CreatePending,
    CreateQueued,
    CreateQueueFailed {
        code: &'static str,
        effect: &'static str,
        reason: Option<serde_json::Value>,
    },
    Conflict,
    BindingQuestion {
        session: SessionRef,
        question: serde_json::Value,
    },
    /// Create succeeded; delivery may have happened or may be blocked.
    DeliveryUnknownOrBlocked {
        session: SessionRef,
    },
    DeliveryTurnFailed { session: SessionRef, diagnostic: serde_json::Value },
    DeliveryBrowserOutcomeUnknown {
        session: SessionRef,
        diagnostic: BrowserSendDiagnostic,
    },
    DeliveryDefinitelyNotSent {
        session: SessionRef,
        reason: Option<String>,
    },
    DeliveryNotSent {
        session: SessionRef,
        diagnostic: Diagnostic,
    },
    StoppedBeforeHandoff {
        session: SessionRef,
    },
    Admitted {
        session: SessionRef,
        receipt: NativeReceipt,
        recovered: bool,
    },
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
    if !matches!(delivery_mode, SendMode::Start | SendMode::Queue) {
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
    let replay = matches!(recovered, RecoveredCreate::Created { .. });
    let session = match recovered {
        RecoveredCreate::Created { session, .. } => session,
        RecoveredCreate::DefinitelyNotSent { diagnostic, .. } => {
            return Ok(super::create_recovery::not_sent_outcome(diagnostic.as_deref()));
        }
        RecoveredCreate::Pending => return Ok(CreatePromptOutcome::CreatePending),
        RecoveredCreate::Unknown => return Ok(CreatePromptOutcome::CreateUnknown),
        RecoveredCreate::Conflict => return Ok(CreatePromptOutcome::Conflict),
        RecoveredCreate::Missing => {
            delivery.check_attachment_support(payload)?;
            let mut parent_grants = grants.to_vec();
            if let Some(parent) = &options.parent {
                let parent = SessionRef(parent.clone());
                parent_grants.extend(policy.session_write_grant(&principal.id, instance, &parent).map_err(|_| GateError::Invalid)?);
                parent_grants.extend(policy.session_read_grant(&principal.id, instance, &parent).map_err(|_| GateError::Invalid)?);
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
            match create {
                CreateResult::Created(session) => {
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
                CreateResult::DefinitelyNotSent { reason } => {
                    return Ok(CreatePromptOutcome::CreateDefinitelyNotSent {
                        reason: Some(reason),
                    });
                }
                CreateResult::Unknown => return Ok(CreatePromptOutcome::CreateUnknown),
                CreateResult::Existing => match authority.recover_create_with_options(
                    identity,
                    grants,
                    instance,
                    request.request_key,
                    payload,
                    options,
                )? {
                    RecoveredCreate::Created { session, .. } => session,
                    RecoveredCreate::DefinitelyNotSent { diagnostic, .. } => {
                        return Ok(super::create_recovery::not_sent_outcome(diagnostic.as_deref()));
                    }
                    RecoveredCreate::Pending => return Ok(CreatePromptOutcome::CreatePending),
                    RecoveredCreate::Conflict => return Ok(CreatePromptOutcome::Conflict),
                    RecoveredCreate::Unknown | RecoveredCreate::Missing => {
                        return Ok(CreatePromptOutcome::CreateUnknown);
                    }
                },
            }
        }
    };
    let new_grant = policy.session_write_grant(&principal.id, instance, &session);
    let mut effective_grants = grants.to_vec();
    if let Ok(Some(grant)) = &new_grant
        && grant.principal == principal.id
        && grant.action == Action::Write
        && grant.resource == PrivateResource::Session(session.clone())
    {
        effective_grants.push(grant.clone());
    }
    if new_grant.is_err()
        || identity
            .authorize(
                &effective_grants,
                &PrivateResource::Session(session.clone()),
                Action::Write,
            )
            .is_err()
    {
        // A prior attempt under the same key may already have reached native;
        // never turn that uncertainty into a fresh no-effect claim.
        let exists = (|| -> Result<bool, GateError> {
            let writer = authority.read_snapshot()?;
            writer.connection().query_row("SELECT EXISTS(SELECT 1 FROM intents WHERE principal=?1 AND target=?2 AND request_key=?3)",rusqlite::params![principal.id.0,session.0,delivery_key],|r|r.get(0)).map_err(|_|GateError::Store)
        })();
        return Ok(if matches!(exists, Ok(false)) {
            CreatePromptOutcome::DeliveryNotSent {
                session,
                diagnostic: grant_diagnostic(if new_grant.is_err() {
                    "session_policy_unavailable"
                } else {
                    "session_write_grant_required"
                }),
            }
        } else {
            CreatePromptOutcome::DeliveryUnknownOrBlocked { session }
        });
    }
    // A child is opened by the first prompt itself. Recover that receipt even on
    // the first call so a crash cannot turn the prompt into another delivery.
    if options.parent.is_some() {
        return match authority.recover_create_with_options(identity, grants, instance, request.request_key, payload, options)? {
            RecoveredCreate::Created {native_input:Some(native_id), address, ..} => Ok(CreatePromptOutcome::Admitted {
                session, receipt:NativeReceipt {target:address, native_id}, recovered:replay,
            }),
            _ => Ok(CreatePromptOutcome::CreateUnknown),
        };
    }
    // A repeated composite request must recover its exact durable delivery
    // receipt, not submit again or erase known admission into UNKNOWN.
    let previous = (|| -> Result<Option<CreatePromptOutcome>, GateError> {
        use crate::application::reconcile::{
            ReceiptBinding, StoredReceipt, dispatch_payload_binding, load_native_receipt,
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
        let mode_drift_match = [SendMode::Start, SendMode::Queue].into_iter().any(|mode| {
            dispatch_payload_binding(
                &DispatchPlan {
                    target: address.clone(),
                    mode,
                    expected_turn: None,
                },
                payload,
            ) == hash
        });
        if hash != expected
            && !(matches!(state.as_str(), "admitted" | "confirmed")
                && raw_receipt.is_some()
                && mode_drift_match)
        {
            return Ok(Some(CreatePromptOutcome::Conflict));
        }
        if state == "rejected" && raw_receipt.is_none() {
            let value = raw_diagnostic
                .as_deref()
                .and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok())
                .unwrap_or(serde_json::Value::Null);
            let raw_no_send = value["native_submit"] == "definitely_not_sent";
            let projected = task_status == "completed"
                && value["isError"] == true
                && value["structuredContent"]["effect"] == "none"
                && value["structuredContent"]["retry"] == "forbidden";
            if (raw_no_send && value["outcome"] == "stopped_before_handoff")
                || (projected && value["structuredContent"]["code"] == "human_stop_active")
            {
                return Ok(Some(CreatePromptOutcome::StoppedBeforeHandoff {
                    session: session.clone(),
                }));
            }
            if (raw_no_send && value["outcome"] == "rejected")
                || (projected && value["structuredContent"]["code"] == "adapter_refused")
            {
                return Ok(Some(CreatePromptOutcome::DeliveryDefinitelyNotSent {
                    session: session.clone(),
                    reason: crate::error::recovered_delivery_reason(&value),
                }));
            }
        }
        if state == "confirmed" && task_status == "completed"
            && let Some(diagnostic) = super::turn_failed::stored(raw_diagnostic.as_deref()) {
            return Ok(Some(CreatePromptOutcome::DeliveryTurnFailed {session:session.clone(),diagnostic}));
        }
        if matches!(state.as_str(), "admitted" | "confirmed") {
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
        if state == "unknown"
            && raw_receipt.is_none()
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
        use crate::application::human_request::{Scope, Store, binding_question};
        let try_question = || {
            let session = match &outcome {
                CreatePromptOutcome::DeliveryBrowserOutcomeUnknown { session, .. }
                | CreatePromptOutcome::DeliveryUnknownOrBlocked { session } => session,
                _ => return None,
            };
            let (address, generation) = authority
                .resolve_session(identity, &effective_grants, session, instance)
                .ok()?;
            let candidate = reader.chatgpt_binding(&address, &delivery_key, None)?;
            if !crate::application::human_request::binding_needs_owner(&candidate) {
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
    Ok(ask(match result {
        Ok(DurableDispatch::Admitted(receipt)) => CreatePromptOutcome::Admitted {
            session,
            receipt,
            recovered: false,
        },
        Ok(DurableDispatch::TurnFailed {receipt,reason}) => CreatePromptOutcome::DeliveryTurnFailed {
            session, diagnostic:super::turn_failed::diagnostic(&reason,receipt.as_ref().map(|r|r.native_id.as_str())),
        },
        Ok(DurableDispatch::DefinitelyNotSent(reason)) => {
            CreatePromptOutcome::DeliveryDefinitelyNotSent { session, reason }
        }
        Err(crate::application::target::TargetError::AttachmentsUnsupported(reason)) => {
            CreatePromptOutcome::DeliveryNotSent {
                session,
                diagnostic: Diagnostic::attachments_unsupported(reason),
            }
        }
        Err(crate::application::target::TargetError::InvalidAttachments(reason)) => {
            CreatePromptOutcome::DeliveryNotSent {
                session,
                diagnostic: Diagnostic::invalid_attachments(reason),
            }
        }
        Ok(DurableDispatch::StoppedBeforeHandoff) => {
            CreatePromptOutcome::StoppedBeforeHandoff { session }
        }
        Ok(DurableDispatch::BrowserOutcomeUnknown(diagnostic)) => {
            CreatePromptOutcome::DeliveryBrowserOutcomeUnknown {
                session,
                diagnostic,
            }
        }
        Ok(DurableDispatch::Unknown | DurableDispatch::NotClaimed) | Err(_) => {
            CreatePromptOutcome::DeliveryUnknownOrBlocked { session }
        }
    }))
}
