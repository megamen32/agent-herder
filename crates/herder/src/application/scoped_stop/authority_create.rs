//! Fresh-root creation under the scoped gate.
use super::*;

impl ScopedAuthority {
    pub fn new(db: PathBuf, gate: PathBuf, generation: String) -> Result<Self, GateError> {
        if !db.is_absolute()
            || !gate.is_absolute()
            || db.parent() != gate.parent()
            || generation.is_empty()
        {
            return Err(GateError::Invalid);
        }
        let migration_epoch = match std::env::var("AGENT_HERDER_MIGRATION_EPOCH") {
            Ok(value)
                if !value.is_empty()
                    && value.len() <= 128
                    && value.trim() == value
                    && !value.chars().any(char::is_control) =>
            {
                Some(value)
            }
            Err(std::env::VarError::NotPresent) => None,
            _ => return Err(GateError::Invalid),
        };
        Ok(Self {
            db,
            gate,
            generation,
            migration_epoch,
            owner_harness: None,
            caller_session: None,
            account_limits: crate::application::coordination::channel_store::ChannelStore::from_env(),
        })
    }

    /// Pin native create receipts to the harness chosen by the trusted launcher.
    pub fn with_owner_harness(mut self, harness: &str) -> Self {
        self.owner_harness = Some(harness.into());
        self
    }

    /// Trusted launcher-only parent session. MCP callers cannot set it.
    pub fn with_caller_session(
        mut self,
        caller: Option<crate::mcp::catalog::DeliveryPeer>,
    ) -> Self {
        self.caller_session = caller;
        self
    }

    pub fn caller_session(&self) -> Option<&crate::mcp::catalog::DeliveryPeer> {
        self.caller_session.as_ref()
    }
    /// The trusted launcher matched a new authority outside the sealed legacy roster.
    /// An existing quarantine, if present, is still read and enforced.
    pub fn without_required_migration_epoch(mut self) -> Self {
        self.migration_epoch = None;
        self
    }

    /// How long the first durable claim of an intent waits for a legitimately
    /// contended gate before the delivery is refused as `scope_busy`. A burst
    /// of parallel operations queues behind each other here.
    pub(super) const ADMISSION_WAIT: std::time::Duration = std::time::Duration::from_secs(5);
    /// How long the phases after the admission wait for the gate. The intent
    /// is already claimed, so the operation continues instead of failing.
    pub(super) const CONTENTION_WAIT: std::time::Duration = std::time::Duration::from_secs(30);
    /// How long a search index write waits behind another owner of the same
    /// store. The index is best effort, so a longer queue skips this update.
    pub(super) const INDEX_WAIT: std::time::Duration = std::time::Duration::from_secs(2);
    /// Hold the same canonical gate from before native creation until the
    /// immutable mapping, all root scopes and scope generation commit together.
    pub fn create_fresh_root<
        C: BoundedFreshRootCreate,
        I: crate::application::target::SessionRefIssuer,
        G: ScopeGenerationIssuer,
    >(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        control: &C,
        issuer: &I,
        generations: &G,
        request: crate::application::target::CreateRequest<'_>,
    ) -> Result<crate::application::target::CreateResult, GateError> {
        self.create_bound_root(
            identity,
            grants,
            control,
            issuer,
            generations,
            &request.into_payload_request(),
            &CodexCreateOptions::default(),
        )
    }

    // Only the composite create path can introduce attachments, after checking
    // its exact delivery adapter. The native root operation receives text only.
    pub(super) fn create_bound_root<
        C: BoundedFreshRootCreate,
        I: crate::application::target::SessionRefIssuer,
        G: ScopeGenerationIssuer,
    >(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        control: &C,
        issuer: &I,
        generations: &G,
        request: &crate::application::target::CreateRequest<'_, SendPayload<'_>>,
        options: &CodexCreateOptions,
    ) -> Result<crate::application::target::CreateResult, GateError> {
        use crate::{
            application::{
                coordination::worker_models::allowed::CreateAdmission, target::CreateResult,
            },
            store::{intents::PrepareResult, lineage::NewCreateLineageIntent},
        };
        let instance = control.instance();
        let target = serde_json::to_string(instance).map_err(|_| GateError::Invalid)?;
        identity
            .authorize(
                grants,
                &PrivateResource::Resource(format!("instance:{target}")),
                Action::Write,
            )
            .map_err(|_| GateError::Invalid)?;
        let Caller::Principal(principal) = identity.caller() else {
            return Err(GateError::Invalid);
        };
        let specification = request.specification;
        if request.request_key.is_empty() || specification.is_empty() {
            return Err(GateError::Invalid);
        }
        let payload = options.payload_hash(instance, specification);
        let mut catalog = None;
        let (gate, mut writer, parent, account_model) = loop {
            let (gate, writer) = self.lock_bounded(Self::CONTENTION_WAIT)?;
            let held: bool = writer.connection().query_row("SELECT EXISTS(SELECT 1 FROM humanstop_holds WHERE scope_ref='global' AND released_at IS NULL) OR EXISTS(SELECT 1 FROM holds WHERE session_ref='global' AND released_at IS NULL)",[],|r|r.get(0)).map_err(|_|GateError::Store)?;
            if held {
                return Err(GateError::Invalid);
            }
            if create_recovery::queued_create_payload(
                writer.connection(),
                &principal.id,
                instance,
                request.request_key,
            )?
            .is_some_and(|bound| bound != payload)
            {
                return Err(GateError::IdempotencyConflict);
            }
            // Recovery of an existing exact request is observational. Quarantine
            // must prevent a fresh intent and native creation, never replay one.
            let existing: Option<String> = writer.connection().query_row(
                "SELECT payload_hash FROM intents WHERE principal=?1 AND target=?2 AND request_key=?3",
                params![principal.id.0, target, request.request_key], |r| r.get(0),
            ).optional().map_err(|_| GateError::Store)?;
            if let Some(existing) = existing {
                return if existing == payload {
                    Ok(CreateResult::Existing)
                } else {
                    Err(GateError::IdempotencyConflict)
                };
            }
            if migration_quarantine::check_locked(
                writer.connection(),
                &self.generation,
                self.migration_epoch.as_deref(),
                instance,
                None,
                Some(request.request_key),
            )?
            .blocked
            {
                return Err(GateError::Invalid);
            }
            let parent = if let Some(reference) = &options.parent {
                let session = SessionRef(reference.clone());
                let (address, _) = self.resolve_session(identity, grants, &session, instance)?;
                if !control.supports_child_create() || self.human_stop_held(identity, grants, &session, instance)? {
                    return Ok(CreateResult::DefinitelyNotSent {reason:"Parent unavailable or stopped".into()});
                }
                Some(address)
            } else { None };
            match self.create_account_admission(
                control,
                options,
                parent.as_ref(),
                catalog.as_deref(),
            ) {
                CreateAdmission::Proceed(model) => {
                    break (gate, writer, parent, model.map(str::to_owned));
                }
                CreateAdmission::Refuse(refusal) => {
                    return Ok(CreateResult::DefinitelyNotSent { reason: refusal.text() });
                }
                CreateAdmission::ReadCatalog => {
                    // This adapter call may block. No intent has been claimed;
                    // repeat the guards and read fresh account rules after it.
                    drop(writer);
                    drop(gate);
                    catalog = Some(control.account_create_models());
                }
            }
        };
        let intent = NewCreateLineageIntent {
            intent_id: request.intent_id,
            task_id: request.task_id,
            creator_ref: &principal.id.0,
            target: &target,
            request_ref: request.request_key,
            payload_hash: &payload,
            now: request.now,
            retain_until: request.retain_until,
        };
        match writer
            .prepare_create_lineage_intent(&intent)
            .map_err(|_| GateError::Store)?
        {
            PrepareResult::Created { .. } => (),
            PrepareResult::Existing { .. } => return Ok(CreateResult::Existing),
            PrepareResult::Conflict { .. } => return Err(GateError::IdempotencyConflict),
        }
        let session = issuer.issue().map_err(|_| GateError::Unavailable)?;
        let generation = generations.issue().map_err(|_| GateError::Unavailable)?;
        if session.0.is_empty()
            || generation.is_empty()
            || session.0.len() > 4096
            || generation.len() > 4096
            || session.0.chars().any(char::is_control)
            || generation.chars().any(char::is_control)
        {
            return Err(GateError::Invalid);
        }
        use crate::application::target::SessionRegistry;
        if writer
            .resolve(&session)
            .map_err(|_| GateError::Unavailable)?
            .is_some()
            || writer
                .connection()
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM humanstop_sessions WHERE scope_generation=?1)",
                    [&generation],
                    |r| r.get::<_, bool>(0),
                )
                .map_err(|_| GateError::Store)?
        {
            return Err(GateError::Invalid);
        }
        if !writer
            .claim_create_exact(&intent)
            .map_err(|_| GateError::Store)?
        {
            return Ok(CreateResult::Existing);
        }
        // The durable intent is claimed above. Release the canonical gate for
        // the native creation: a slow create must not serialize every other
        // session behind it, and a lost answer stays recoverable through the
        // claimed intent and its request key.
        drop(writer);
        drop(gate);
        let mut input = None;
        let created = if let Some(parent) = parent {
            control.create_child(&parent.native_session_id, request.intent_id, specification.text).map(|receipt| {
                input = Some(receipt.native_id);
                receipt.target
            })
        } else {
            let selected = account_model.map(|model| CodexCreateOptions {
                model: Some(model),
                ..options.clone()
            });
            control.create_root_with_options(
                request.request_key, specification.text, selected.as_ref().unwrap_or(options),
            )
        };
        // Re-acquire the gate to commit the mapping of the created session.
        let (gate, mut writer) = self.lock_bounded(Self::CONTENTION_WAIT)?;
        let address = match created {
            Err(SubmitError::DefinitelyNotSent { reason }) => {
                writer
                    .mark_create_rejected(&intent, &reason)
                    .map_err(|_| GateError::Store)?;
                return Ok(CreateResult::DefinitelyNotSent { reason });
            }
            Ok(a)
                if a.instance == *instance
                    && !a.native_session_id.is_empty()
                    && a.native_session_id.len() <= 4096
                    && !a.native_session_id.chars().any(char::is_control) =>
            {
                a
            }
            _ => {
                writer
                    .mark_create_unknown(&intent)
                    .map_err(|_| GateError::Store)?;
                return Ok(CreateResult::Unknown);
            }
        };
        // Native nesting is independent of the caller's delegation and callback lineage.
        let mut receipt=serde_json::json!({"version":1,"request_key":request.request_key,"instance":address.instance,"native_session_id":address.native_session_id,"session_ref":session.0,"parent_ref":null});
        if let Some(harness) = &self.owner_harness {
            receipt["harness"] = serde_json::json!(harness);
        }
        if let Some(input) = input {
            receipt["native_parent"] = serde_json::json!(options.parent);
            receipt["native_input"] = serde_json::json!(input);
        }
        let receipt = receipt.to_string();
        match writer.commit_created_scoped_root(
            &gate,
            &intent,
            &session.0,
            &address,
            None,
            &generation,
            &receipt,
        ) {
            Ok(true) => Ok(CreateResult::Created(session)),
            _ => {
                writer
                    .mark_create_unknown(&intent)
                    .map_err(|_| GateError::Store)?;
                Ok(CreateResult::Unknown)
            }
        }
    }
}
