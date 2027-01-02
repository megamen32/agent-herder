use super::*;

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
            delivery_clock: Arc::new(utc_now),
            delivery_mode: SendMode::Start,
            automatic_continuation: true,
            delivery_keys: None,
            policy: None,
        })
    }
    /// The delivery record clock is supplied by trusted server composition.
    /// A deterministic clock also permits tests of expired receipts without editing durable evidence.
    pub fn with_delivery_clock(
        mut self,
        clock: Arc<dyn Fn() -> Result<String, ()> + Send + Sync>,
    ) -> Self {
        self.delivery_clock = clock;
        self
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
        policy: Arc<dyn super::super::create_prompt::FreshSessionGrantPolicy + Send + Sync>,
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
    pub(super) fn read_receipt(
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
        let terminal_failure = (state == "confirmed" && status == "completed")
            .then(|| super::super::turn_failed::stored(result.as_deref())).flatten();
        if state == "confirmed" && receipt.is_none() && terminal_failure.is_none() {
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
        let mut evidence = json!({"version":1,"complete":true,"found":true,"session_ref":session.0,
            "request_key":request_key,"task_ref":task_ref,"target":target,"delivery_mode":mode,
            "effective_delivery_mode":effective,
            "automatic_continuation":self.automatic_continuation,
            "reserved_payload_hash":reserved.as_ref().map(|v|&v.payload_hash),
            "state":state,"payload_hash":payload_hash,"task_status":status,
            "native_receipt":receipt,"task_result":result});
        if let Some(failure) = terminal_failure {
            evidence["turn_failure"] = failure;
        }
        Ok(evidence)
    }
}
