//! Fenced delivery adapter for an authenticated NativeServer application.
use super::task_reconcile::{ScopedReceiptReconciler, TaskReconciler};
use crate::{
    application::{
        delivery_keys::DeliveryKeyRegistry,
        reconcile::dispatch_payload_binding_with_sender,
        scoped_stop::{BoundedNativeHandoff, GateError, ScopedAuthority},
        target::{DeliverRequest, deliver_scoped},
    },
    auth::identity::{Action, Caller, ConnectionIdentity, Grant, PrivateResource},
    domain::{
        adapter::{
            Admission, DispatchPlan, NativeSessionReader, RequestKey, SendCommand, SendMode,
            SendPayload, SubmitError,
        },
        address::{InstanceRef, SessionRef},
    },
    error::Diagnostic,
    mcp::{
        catalog,
        transport::{ApplicationFuture, ApplicationPort},
    },
};
use rmcp::model::CallToolResult;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

/// All dependencies, the exact instance, grants and retention come from trusted
/// server composition, never from request metadata.
pub struct ScopedDeliverApplication<R, C> {
    authority: Arc<ScopedAuthority>,
    instance: InstanceRef,
    grants: Vec<Grant>,
    reader: Arc<R>,
    control: Arc<C>,
    retain_until: String,
    delivery_mode: SendMode,
    automatic_continuation: bool,
    delivery_keys: Option<Arc<DeliveryKeyRegistry>>,
    policy: Option<Arc<dyn super::create_prompt::FreshSessionGrantPolicy + Send + Sync>>,
}

fn is_composed_delivery_mode(mode: SendMode) -> bool {
    matches!(mode, SendMode::Start | SendMode::Queue | SendMode::Current)
}
impl<R, C> ScopedDeliverApplication<R, C> {
    pub fn new(
        authority: Arc<ScopedAuthority>,
        instance: InstanceRef,
        grants: Vec<Grant>,
        reader: Arc<R>,
        control: Arc<C>,
        retain_until: String,
    ) -> Result<Self, ()> {
        if retain_until.is_empty() {
            return Err(());
        }
        Ok(Self {
            authority,
            instance,
            grants,
            reader,
            control,
            retain_until,
            delivery_mode: SendMode::Start,
            automatic_continuation: true,
            delivery_keys: None,
            policy: None,
        })
    }
    /// Restrict this application to the mode selected by trusted composition.
    /// Current is admitted here so a busy session can be steered through the
    /// native adapter using its observed turn identity.
    pub fn with_delivery_mode(mut self, mode: SendMode) -> Result<Self, ()> {
        if !is_composed_delivery_mode(mode) {
            return Err(());
        }
        self.delivery_mode = mode;
        Ok(self)
    }
    /// Policy is trusted server composition; it supplies exact grants only.
    pub fn with_policy(
        mut self,
        policy: Arc<dyn super::create_prompt::FreshSessionGrantPolicy + Send + Sync>,
    ) -> Self {
        self.policy = Some(policy);
        self
    }

    /// Automatic continuation capability comes from the initialized native
    /// adapter. It does not disable explicit human delivery or receipt reads.
    pub fn with_automatic_continuation(mut self, allowed: bool) -> Self {
        self.automatic_continuation = allowed;
        self
    }

    pub fn with_delivery_keys(mut self, registry: Arc<DeliveryKeyRegistry>) -> Self {
        self.delivery_keys = Some(registry);
        self
    }

    /// Read one exact durable delivery without native I/O or task mutation.
    /// HumanStop blocks effects, not the caller's authorized receipt history.
    fn read_receipt(
        &self,
        identity: &ConnectionIdentity,
        session_ref: String,
        request_key: String,
    ) -> Result<serde_json::Value, &'static str> {
        use crate::application::reconcile::{
            ReceiptBinding, StoredReceipt, load_native_receipt, load_receipt_sender,
        };
        use rusqlite::{OptionalExtension, params};
        let Caller::Principal(principal) = identity.caller() else {
            return Err("unauthorized");
        };
        if session_ref.is_empty()
            || request_key.is_empty()
            || request_key.len() > 4096
            || request_key.chars().any(char::is_control)
        {
            return Err("invalid_request");
        }
        let session = SessionRef(session_ref);
        if session.0.starts_with("claude-web:") {
            let cloud_session =
                crate::application::claude_web_parent::cloud_wait_session(&session.0)
                    .ok_or("invalid_cloud_session")?;
            let resource = PrivateResource::Resource(format!(
                "instance:{}",
                serde_json::to_string(&self.instance).map_err(|_| "store_unavailable")?
            ));
            identity
                .authorize(&self.grants, &resource, Action::Write)
                .map_err(|_| "session_grant_required")?;
            let child = cloud_delivery_child(&principal.id.0, cloud_session);
            let key = crate::application::completion::outbox_key(&child.0, &request_key);
            let status = self
                .authority
                .callback_store(|writer| {
                    crate::application::completion::outbox_status(writer.connection(), &key)
                })
                .map_err(|_| "store_unavailable")?;
            return Ok(json!({
                "version":1,"complete":true,"found":status.is_some(),
                "kind":"claude_web_delivery","session_ref":session.0,
                "request_key":request_key,"delivery":status
            }));
        }
        let mut grants = self.grants.clone();
        if let Some(policy) = &self.policy
            && let Some(grant) = policy
                .session_read_grant(&principal.id, &self.instance, &session)
                .map_err(|_| "policy_unavailable")?
        {
            if grant.principal != principal.id
                || grant.action != Action::Read
                || grant.resource != PrivateResource::Session(session.clone())
            {
                return Err("session_grant_required");
            }
            grants.push(grant);
        }
        identity
            .authorize(
                &grants,
                &PrivateResource::Session(session.clone()),
                Action::Read,
            )
            .map_err(|_| "session_grant_required")?;
        let (address, generation) = self
            .authority
            .resolve_session_read(identity, &grants, &session, &self.instance)
            .map_err(|_| "session_unavailable")?;
        let reserved = if DeliveryKeyRegistry::applies(&request_key) {
            self.delivery_keys
                .as_ref()
                .ok_or("canonical_key_registry_unavailable")?
                .lookup(&principal.id.0, &session.0, &address, &request_key)
                .map_err(|e| {
                    if e.kind() == std::io::ErrorKind::AlreadyExists {
                        "idempotency_conflict"
                    } else {
                        "canonical_key_registry_unavailable"
                    }
                })?
        } else {
            None
        };
        let suffix = delivery_suffix(&principal.id.0, &session.0, &request_key);
        let task_ref = format!("mcp-delivery-task:{suffix}");
        let intent_ref = format!("mcp-delivery-intent:{suffix}");
        let writer = self
            .authority
            .read_snapshot()
            .map_err(|_| "scope_unavailable")?;
        let current: bool = writer.connection().query_row(
            "SELECT EXISTS(SELECT 1 FROM session_bindings b JOIN humanstop_sessions s ON s.session_ref=b.session_ref WHERE b.session_ref=?1 AND b.node_ref=?2 AND b.instance_id=?3 AND b.native_session_id=?4 AND s.authority_generation=?5 AND s.scope_generation=?6)",
            params![session.0,address.instance.node.0,address.instance.instance_id,address.native_session_id,self.authority.generation,generation],
            |row|row.get(0)).map_err(|_|"store_unavailable")?;
        if !current {
            return Err("session_binding_changed");
        }
        // The key create returned for a parent notification reads here like
        // any delivery key: same tool, same child authorization.
        if request_key.starts_with("parent-callback:") {
            return Ok(
                match crate::application::completion::outbox_status(
                    writer.connection(),
                    &request_key,
                ) {
                    Some(callback) => {
                        json!({"version":1,"complete":true,"found":true,"kind":"parent_callback",
                        "session_ref":session.0,"request_key":request_key,"callback":callback})
                    }
                    None => {
                        json!({"version":1,"complete":true,"found":false,"kind":"parent_callback",
                        "session_ref":session.0,"request_key":request_key})
                    }
                },
            );
        }
        let mode = match self.delivery_mode {
            SendMode::Queue => "queue",
            SendMode::Start => "start",
            _ => return Err("unsupported_mode"),
        };
        let target = json!({"node_ref":address.instance.node.0,"instance_ref":address.instance.instance_id,
            "native_session_id":address.native_session_id});
        let row: Option<(String,String,String,Option<String>)> = writer.connection().query_row(
            "SELECT i.state,i.payload_hash,t.status,t.result_json FROM intents i JOIN tasks t ON t.task_id=i.task_id WHERE i.intent_id=?1 AND i.task_id=?2 AND i.principal=?3 AND t.principal=?3 AND i.target=?4 AND i.request_key=?5",
            params![intent_ref,task_ref,principal.id.0,session.0,request_key],
            |row|Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?)))
            .optional().map_err(|_|"store_unavailable")?;
        let Some((state, payload_hash, status, result)) = row else {
            return Ok(
                json!({"version":1,"complete":true,"found":false,"session_ref":session.0,
                "request_key":request_key,"task_ref":task_ref,"target":target,"delivery_mode":mode,
                "automatic_continuation":self.automatic_continuation,
                "reserved_payload_hash":reserved.as_ref().map(|v|&v.payload_hash)}),
            );
        };
        if !matches!(
            state.as_str(),
            "prepared" | "dispatching" | "admitted" | "confirmed" | "rejected" | "unknown"
        ) {
            return Err("delivery_state_invalid");
        }
        if DeliveryKeyRegistry::applies(&request_key)
            && reserved
                .as_ref()
                .is_none_or(|v| v.payload_hash != payload_hash)
        {
            return Err("canonical_key_binding_unavailable");
        }
        let binding = ReceiptBinding {
            intent_id: &intent_ref,
            principal: &principal.id.0,
            target_ref: &session.0,
            request_key: &request_key,
            address: &address,
        };
        let sender =
            load_receipt_sender(writer.connection(), &binding).map_err(|_| "store_unavailable")?;
        let receipt = match load_native_receipt(writer.connection(), &binding)
            .map_err(|_| "store_unavailable")?
        {
            StoredReceipt::Found(receipt) => {
                Some(json!({"native_id":receipt.native_id,"target":receipt.target,"sender":sender}))
            }
            StoredReceipt::Unknown => None,
        };
        if state == "confirmed" && receipt.is_none() {
            return Err("delivery_receipt_unavailable");
        }
        let result = result
            .map(|raw| serde_json::from_str::<serde_json::Value>(&raw))
            .transpose()
            .map_err(|_| "store_unavailable")?;
        // The effective mode is the one the adapter accepted, not the guess
        // the caller made. It is durable with the intent.
        let effective: Option<String> = writer.connection().query_row(
            "SELECT value_json FROM settings WHERE scope=?1 AND setting_key='codex.delivery_mode'",
            params![intent_ref], |row|row.get::<_, String>(0)).optional().map_err(|_|"store_unavailable")?;
        let effective = effective.and_then(|raw| serde_json::from_str::<String>(&raw).ok());
        Ok(
            json!({"version":1,"complete":true,"found":true,"session_ref":session.0,
            "request_key":request_key,"task_ref":task_ref,"target":target,"delivery_mode":mode,
            "effective_delivery_mode":effective,
            "automatic_continuation":self.automatic_continuation,
            "reserved_payload_hash":reserved.as_ref().map(|v|&v.payload_hash),
            "state":state,"payload_hash":payload_hash,"task_status":status,
            "native_receipt":receipt,"task_result":result}),
        )
    }
}
struct KeyBoundHandoff<'a, C> {
    inner: &'a C,
    registry: Option<&'a DeliveryKeyRegistry>,
    principal: &'a str,
    session: &'a str,
    request_key: &'a str,
    sender: Option<&'a catalog::DeliveryPeer>,
}
impl<C: BoundedNativeHandoff> BoundedNativeHandoff for KeyBoundHandoff<'_, C> {
    fn current_turn_settings(
        &self,
        address: &crate::domain::address::SessionAddress,
    ) -> Result<crate::domain::turn_settings::TurnSettings, SubmitError> {
        self.inner.current_turn_settings(address)
    }
    fn codex_turn_settings(&self) -> bool { self.inner.codex_turn_settings() }
    fn model_switch(&self) -> bool { self.inner.model_switch() }
    fn preferred_delivery_mode(&self) -> Option<SendMode> {
        self.inner.preferred_delivery_mode()
    }
    fn supports_attachments(&self) -> bool {
        self.inner.supports_attachments()
    }
    fn attachment_refusal_reason(&self) -> Option<&'static str> {
        self.inner.attachment_refusal_reason()
    }
    fn requires_attachment_caption(&self) -> bool {
        self.inner.requires_attachment_caption()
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
        if DeliveryKeyRegistry::applies(self.request_key) {
            let binding = self.registry.and_then(|registry| {
                registry
                    .lookup(self.principal, self.session, &plan.target, self.request_key)
                    .ok()
                    .flatten()
            });
            let expected = dispatch_payload_binding_with_sender(&plan, payload, self.sender);
            if key.0 != self.request_key
                || binding.is_none_or(|binding| binding.payload_hash != expected)
            {
                return Err(SubmitError::DefinitelyNotSent {
                    reason: "canonical delivery key binding changed before native admission".into(),
                });
            }
        }
        self.inner.submit_bounded_payload(plan, payload, key)
    }
}
pub(super) fn utc_now() -> Result<String, ()> {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| ())?
        .as_secs();
    let seconds: libc::time_t = seconds.try_into().map_err(|_| ())?;
    let mut tm = std::mem::MaybeUninit::<libc::tm>::uninit();
    if unsafe { libc::gmtime_r(&seconds, tm.as_mut_ptr()) }.is_null() {
        return Err(());
    }
    let tm = unsafe { tm.assume_init() };
    Ok(format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec
    ))
}
fn delivery_suffix(principal: &str, session_ref: &str, request_key: &str) -> String {
    let identity = serde_json::to_vec(&("mcp-deliver-v1", principal, session_ref, request_key))
        .expect("string tuple serializes");
    Sha256::digest(identity)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn cloud_delivery_child(principal: &str, session: &str) -> SessionRef {
    let identity = serde_json::to_vec(&(principal, session)).expect("string tuple serializes");
    SessionRef(format!(
        "cloud-delivery:{}",
        Sha256::digest(identity)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    ))
}

fn cloud_delivery_status(status: serde_json::Value) -> Result<serde_json::Value, &'static str> {
    if status["state"] == "unknown" || status["last_attempt"]["outcome"] == "sending" {
        Err("delivery_state_unknown")
    } else {
        Ok(status)
    }
}

fn cloud_delivery(
    authority: &ScopedAuthority,
    principal: &str,
    session: &str,
    message: &str,
    request_key: &str,
    send: impl FnOnce() -> Result<serde_json::Value, crate::application::completion::ParentSinkError>,
) -> Result<serde_json::Value, &'static str> {
    use crate::{
        application::completion::{Admission, CompletionCore, outbox_key, outbox_status},
        domain::completion::ChildCompletion,
    };
    let child = cloud_delivery_child(principal, session);
    let parent = SessionRef(format!("claude-web:{session}"));
    let event = ChildCompletion {
        event_id: request_key.into(),
        child: child.clone(),
        parent: Some(parent),
        confirmed: true,
        parent_stopped: false,
    };
    let key = outbox_key(&child.0, request_key);
    let payload = json!({"kind":"explicit_cloud_delivery","message":message});
    let admission = authority
        .callback_store(|writer| {
            let held: bool = writer
                .connection()
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM humanstop_holds WHERE released_at IS NULL AND scope_ref IN ('global', ?1)) OR EXISTS(SELECT 1 FROM holds WHERE released_at IS NULL AND session_ref IN ('global', ?2))",
                    rusqlite::params![format!("session:{}", event.parent.as_ref().unwrap().0), event.parent.as_ref().unwrap().0],
                    |row| row.get(0),
                )
                .map_err(|_| "store_unavailable")?;
            if held {
                return Err("delivery_blocked");
            }
            CompletionCore::new(writer, now_ms)
                .accept_delivery(&event, payload)
                .map_err(|_| "store_unavailable")
        })
        .map_err(|_| "store_unavailable")?
        ?;
    match admission {
        Admission::Conflict => return Err("idempotency_conflict"),
        Admission::Invalid => return Err("invalid_request"),
        Admission::TooLarge => return Err("payload_too_large"),
        Admission::Accepted | Admission::Duplicate => {}
    }
    let existing = authority
        .callback_store(|writer| outbox_status(writer.connection(), &key))
        .map_err(|_| "delivery_state_unknown")?;
    if existing
        .as_ref()
        .is_some_and(|status| status["finished"] == true)
    {
        return Ok(existing.unwrap());
    }
    let lease = authority
        .callback_store(|writer| CompletionCore::new(writer, now_ms).acquire_lease(&event, 600_000))
        .map_err(|_| "delivery_state_unknown")?;
    let Ok(lease) = lease else {
        return cloud_delivery_status(existing.ok_or("delivery_unavailable")?);
    };
    let attempted = send();
    let settled = authority
        .settle_callback(|writer| {
            let mut core = CompletionCore::new(writer, now_ms);
            match &attempted {
                Ok(receipt) => core.complete(&event, lease, Some(receipt.clone())),
                Err(error) if error.code == "cloud_session_not_found" => core.complete(
                    &event,
                    lease,
                    Some(json!({"outcome":"cloud_session_not_found"})),
                ),
                Err(error) => core.release(&event, lease, error),
            }
        })
        .map_err(|_| "delivery_state_unknown")?
        .map_err(|_| "delivery_state_unknown")?;
    if !settled {
        return Err("delivery_state_unknown");
    }
    let status = authority
        .callback_store(|writer| outbox_status(writer.connection(), &key))
        .map_err(|_| "delivery_state_unknown")?
        .ok_or("delivery_state_unknown")?;
    cloud_delivery_status(status)
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}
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
                if request_key.is_empty()
                    || request_key.len() > 4096
                    || request_key.chars().any(char::is_control)
                    || message.is_empty()
                    || attachments.as_ref().is_some_and(|items| !items.is_empty())
                    || settings.is_some()
                    || expected_turn.is_some()
                    || mode != catalog::DeliveryMode::Start
                {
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
                        let receipt = status.get("receipt");
                        if receipt
                            .is_some_and(|value| value["outcome"] == "cloud_session_not_found")
                        {
                            CallToolResult::structured_error(json!({
                                "code":"cloud_session_not_found","effect":"none","receipt":status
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
            let now = match utc_now() {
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
                let (address, _) = authority.resolve_session(&identity, &grants, &session, &instance)?;
                let payload = SendPayload::new(&message, &attachments)
                    .map_err(GateError::InvalidAttachments)?.with_settings(settings.as_ref());
                let attachment_check = control.check_attachment_support(payload);
                let expected = dispatch_payload_binding_with_sender(
                    &DispatchPlan { target: address.clone(), mode, expected_turn: expected_turn.clone() },
                    payload, sender.as_ref(),
                );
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
                    let Some(registry)=delivery_keys.as_ref() else {return Ok("registry_unavailable")};
                    let binding = if attachment_check.is_ok() {
                        registry.reserve(&principal_id, &session.0, &address, &request_key, &expected)
                    } else {
                        // Read an old reservation after a capability change. A fresh
                        // unsupported request must never consume the key.
                        match registry.lookup(&principal_id, &session.0, &address, &request_key) {
                            Ok(Some(binding)) if binding.payload_hash != expected => return Ok("conflict"),
                            Ok(None) if recorded.is_some() => return Ok("registry_unavailable"),
                            Ok(_) => Ok(()),
                            Err(error) => Err(error),
                        }
                    };
                    if let Err(error)=binding {
                        return Ok(if error.kind()==std::io::ErrorKind::AlreadyExists {"conflict"}else{"registry_unavailable"});
                    }
                }
                match recorded {
                    Some(hash) if hash!=expected => return Ok("conflict"),
                    Some(_) => return Ok(if authority.get_delivery_task(&identity,&grants,&lookup_inside)?.is_some(){"task"}else{"unknown"}),
                    None=>(),
                }
                attachment_check?;
                // Native reads/replays above remain available. Every fresh MCP
                // handoff is machine-originated, regardless of caller metadata.
                let migration = match authority.migration_decision(&instance,Some(&address.native_session_id),Some(&request_key)) {
                    Ok(value) => value,
                    Err(_) => return Ok("migration_unavailable"),
                };
                if migration.blocked { return Ok("migration_quarantined"); }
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
                if let Ok(crate::application::reconcile::DurableDispatch::Admitted(receipt)) = &result {
                    let _ = authority.record_first_delivery(&session.0, delivery_caller.as_ref());
                    if let Some(parent) = sender.as_ref().filter(|peer| crate::application::claude_web_parent::is_claude_web(peer)) {
                        let callback = crate::application::claude_web_parent::CloudCompletion {
                            sender: parent.clone(), turn_id: receipt.native_id.clone(), name: None, not_before_ms: None,
                        };
                        let _ = authority.enroll_store(|mut writer| callback.enroll(&mut writer, &session, &now));
                    }
                }
                // Native admission is authoritative even when resolution or mode
                // negotiation changed the exact dispatch hash during delivery.
                if matches!(
                    result,
                    Ok(crate::application::reconcile::DurableDispatch::Admitted(_))
                ) {
                    return Ok("task");
                }
                // Otherwise the durable intent is the reconciliation surface.
                match lookup()? {
                    Some(hash) if hash != expected => Ok("conflict"),
                    Some(_) => Ok(if authority
                        .get_delivery_task(&identity, &grants, &lookup_inside)?
                        .is_some()
                    {
                        "task"
                    } else {
                        "unknown"
                    }),
                    None => Ok(match result {
                        Err(crate::application::target::TargetError::Busy) => "busy",
                        Err(crate::application::target::TargetError::Store) => "unknown",
                        Ok(crate::application::reconcile::DurableDispatch::DefinitelyNotSent(_)) => {
                            "refused:not_sent"
                        }
                        Err(error) => {
                            eprintln!("[deliver {}] refused: {error:?}", session.0);
                            refusal_reason(&error)
                        }
                        Ok(other) => super::blocked_reason::log_blocked(&session.0, &other),
                    }),
                }
            }).await;
            match run {
                Ok(Ok("task")) => Some(CallToolResult::structured(
                    json!({"_herder_delivery_task":task_lookup}),
                )),
                Ok(Ok("conflict")) => Some(CallToolResult::structured_error(
                    json!({"code":"idempotency_conflict","effect":"unknown","retry":"forbidden"}),
                )),
                Ok(Ok("blocked")) => Some(CallToolResult::structured_error(
                    json!({"code":"delivery_blocked","effect":"none"}),
                )),
                Ok(Ok(refused)) if refused.starts_with("refused:") => {
                    Some(CallToolResult::structured_error(json!({
                        "code": "delivery_refused",
                        "effect": "none",
                        "reason": &refused["refused:".len()..],
                    })))
                }
                Ok(Ok("migration_quarantined")) => Some(CallToolResult::structured_error(
                    json!({"code":"legacy_migration_quarantined","effect":"none"}),
                )),
                Ok(Ok("migration_unavailable")) => Some(CallToolResult::structured_error(
                    json!({"code":"legacy_migration_unavailable","effect":"none"}),
                )),
                Ok(Ok("registry_unavailable")) => Some(CallToolResult::structured_error(
                    json!({"code":"canonical_key_registry_unavailable","effect":"none"}),
                )),
                // The canonical gate was held by another operation. Nothing was
                // submitted, so the same request key stays safe to retry.
                Ok(Ok("busy")) | Ok(Err(GateError::Busy)) => Some(
                    CallToolResult::structured_error(json!(Diagnostic::scope_busy())),
                ),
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
/// A short, stable reason for a refused delivery, so a caller can tell an
/// unknown session from a stale snapshot without reading server logs.
fn refusal_reason(error: &crate::application::target::TargetError) -> &'static str {
    use crate::application::target::TargetError as E;
    match error {
        E::Unauthorized => "refused:unauthorized",
        E::RegistryUnavailable => "refused:registry_unavailable",
        E::NotFound => "refused:session_not_found",
        E::InvalidAddress => "refused:invalid_address",
        E::WrongInstance => "refused:wrong_instance",
        E::CreateReceiptMismatch => "refused:create_receipt_mismatch",
        E::ReadUnavailable => "refused:native_read_unavailable",
        E::SnapshotMismatch => "refused:native_snapshot_mismatch",
        E::Decision(decision) => {
            use crate::domain::adapter::DecisionError as D;
            match decision {
                D::Stopped => "refused:session_stopped",
                D::UnsupportedMode(_) => "refused:mode_unsupported",
                D::SupportUnknown(_) => "refused:mode_support_unknown",
                D::Unavailable => "refused:session_unavailable",
                D::AvailabilityUnknown => "refused:availability_unknown",
                D::Denied => "refused:denied",
                D::AuthorizationUnknown => "refused:authorization_unknown",
                D::ActivityUnknown => "refused:activity_unknown",
                D::ModeRequiresBusy => "refused:mode_requires_busy",
                D::ModeRequiresIdle => "refused:mode_requires_idle",
                #[allow(unreachable_patterns)]
                _ => "refused:session_not_ready",
            }
        }
        E::AttachmentsUnsupported(_) => "refused:attachments_unsupported",
        E::InvalidAttachments(_) => "refused:invalid_attachments",
        E::Conflict => "refused:conflict",
        E::Busy => "refused:busy",
        E::Store => "refused:store",
    }
}
#[cfg(test)]
mod tests {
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
}
