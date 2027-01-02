use super::*;

impl WaitAutomationApplication {
    pub fn new(
        source: Arc<DependencySource>,
        registry: Arc<DependencyRegistry>,
        deliver: Arc<dyn ApplicationPort>,
        delivery_mode: catalog::DeliveryMode,
        reconciler: Arc<dyn super::super::task_reconcile::TaskReconciler>,
        policy: Arc<dyn super::super::create_prompt::FreshSessionGrantPolicy + Send + Sync>,
    ) -> Self {
        Self {
            authority: source.authority.clone(),
            source,
            registry,
            deliver,
            delivery_mode,
            reconciler,
            policy,
            automatic_continuation: AtomicBool::new(true),
            recovery_handoff: None,
            workflow_jobs: None,
            external_runtime_available: false,
            watchdog: None,
            watchdog_schedule: Default::default(),
        }
    }
    pub fn with_automatic_continuation(mut self, allowed: bool) -> Self {
        *self.automatic_continuation.get_mut() = allowed;
        self
    }

    pub(super) async fn refresh_automatic_continuation(&self) -> Result<bool> {
        let Some(check) = self.source.check_automatic_continuation() else {
            return Ok(self.automatic_continuation.load(Ordering::Relaxed));
        };
        let supported = check.await?;
        self.automatic_continuation
            .store(supported, Ordering::Relaxed);
        Ok(supported)
    }

    pub(crate) async fn require_automatic_continuation(&self, session_ref: &str) -> Result<()> {
        if cloud_wait_session(session_ref).is_none()
            && !self.refresh_automatic_continuation().await?
        {
            return Err(CONTINUATION_UNSUPPORTED);
        }
        Ok(())
    }
    pub fn with_recovery_handoff(
        mut self,
        handoff: Option<LegacyRecoveryHandoff>,
        probe: Arc<dyn RecoveryListing>,
    ) -> Self {
        self.recovery_handoff = handoff.map(|h| (h, probe));
        self
    }
    pub fn with_workflow_jobs(
        mut self,
        jobs: Option<Arc<crate::application::automation_jobs::JobRegistry>>,
    ) -> Self {
        self.workflow_jobs = jobs.clone();
        if jobs.is_some() {
            self.external_runtime_available = true;
        }
        self
    }
    pub fn with_external_runtime(mut self, available: bool) -> Self {
        self.external_runtime_available = available;
        self
    }
    pub(super) fn job_registry(
        &self,
        identity: &ConnectionIdentity,
    ) -> Result<Arc<crate::application::automation_jobs::JobRegistry>> {
        self.principal(identity)?;
        if !self.external_runtime_available {
            return Err("workflow_runtime_unavailable");
        }
        self.workflow_jobs
            .clone()
            .ok_or("workflow_runtime_unavailable")
    }
    pub(super) fn principal<'a>(&self, identity: &'a ConnectionIdentity) -> Result<&'a str> {
        self.source.principal(identity)
    }
    pub(super) fn scope(principal: &str) -> String {
        format!("automation:canonical-wait:{principal}")
    }
    pub(super) fn rule_key(rule_ref: &str) -> String {
        format!("rule:{rule_ref}")
    }
    pub(super) fn state_key(rule_ref: &str) -> String {
        format!("state:{rule_ref}")
    }
    pub(super) fn rule_ref(principal: &str, session: &str, key: &str) -> String {
        format!(
            "wait-rule:{}",
            hex(&Sha256::digest(
                serde_json::to_vec(&("canonical-wait-v1", principal, session, key))
                    .unwrap_or_default()
            ))
        )
    }
    pub(super) fn decode_rule(
        raw: &str,
        principal: &str,
        reference: Option<&str>,
    ) -> Result<WaitRule> {
        let rule: WaitRule = serde_json::from_str(raw).map_err(|_| "store_unavailable")?;
        if rule.version != 1
            || rule.principal != principal
            || rule.kind() == "invalid"
            || rule.rule_ref != Self::rule_ref(principal, &rule.session_ref, &rule.request_key)
            || reference.is_some_and(|r| r != rule.rule_ref)
            || rule.target.session_ref != rule.session_ref
        {
            return Err("store_unavailable");
        }
        Ok(rule)
    }
    pub(super) fn read_rule(&self, principal: &str, rule_ref: &str) -> Result<Option<WaitRule>> {
        let writer = self
            .authority
            .read_snapshot()
            .map_err(|_| "scope_unavailable")?;
        writer
            .get_setting(&Self::scope(principal), &Self::rule_key(rule_ref))
            .map_err(|_| "store_unavailable")?
            .map(|raw| Self::decode_rule(&raw, principal, Some(rule_ref)))
            .transpose()
    }
    pub(super) fn rules(&self, principal: &str) -> Result<Vec<WaitRule>> {
        let writer = self
            .authority
            .read_snapshot()
            .map_err(|_| "scope_unavailable")?;
        Self::rules_locked(&writer, principal, &self.source.instance)
    }
    pub(super) fn rules_locked(
        writer: &Writer,
        principal: &str,
        instance: &InstanceRef,
    ) -> Result<Vec<WaitRule>> {
        let rules: Vec<_> = writer
            .list_settings(&Self::scope(principal), "rule:")
            .map_err(|_| "store_unavailable")?
            .into_iter()
            .map(|(_, raw)| Self::decode_rule(&raw, principal, None))
            .collect::<Result<_>>()?;
        Ok(rules
            .into_iter()
            .filter(|r| r.target.owner.address().instance == *instance)
            .collect())
    }
    pub fn owns_rule(&self, principal: &str, rule_ref: &str) -> std::result::Result<bool, ()> {
        self.read_rule(principal, rule_ref)
            .map(|r| r.is_some_and(|r| r.target.owner.address().instance == self.source.instance))
            .map_err(|_| ())
    }
    pub(super) fn read_state_locked(writer: &Writer, rule: &WaitRule) -> Result<(u64, WaitState)> {
        let (revision, raw) = writer
            .get_setting_versioned(
                &Self::scope(&rule.principal),
                &Self::state_key(&rule.rule_ref),
            )
            .map_err(|_| "store_unavailable")?
            .ok_or("wait_state_missing")?;
        Ok((revision, Self::decode_state(&raw, rule)?))
    }
    pub(super) fn decode_state(raw: &str, rule: &WaitRule) -> Result<WaitState> {
        let state: WaitState = serde_json::from_str(raw).map_err(|_| "store_unavailable")?;
        if !matches!(
            state.phase.as_str(),
            "armed"
                | "paused"
                | "cancelled"
                | "dispatching"
                | "waiting_receipt"
                | "delivery_unknown"
                | "confirmed"
                | "rejected"
                | "failed"
        ) {
            return Err("invalid_wait_state");
        }
        if state.selected_turns.iter().any(|(session, selected)| {
            !rule.next_dependencies.contains(session)
                || !rule.dependencies.iter().any(|p| p.session_ref == *session
                    && p.native_turn.as_ref().is_some_and(|t| t.turn_id != selected.turn_id))
        }) || state.completed_dependencies.iter().any(|(session, turn)| {
            !turn.status.terminal()
                || !rule.dependencies.iter().any(|p| {
                    p.session_ref == *session
                        && if rule.next_dependencies.contains(session) {
                            state
                                .selected_turns
                                .get(session)
                                .is_some_and(|selected| selected.turn_id == turn.turn_id)
                        } else {
                            p.native_turn.as_ref().is_some_and(|captured| captured.turn_id == turn.turn_id)
                        }
                })
        }) || state
            .delivery_task
            .as_ref()
            .is_some_and(|task| task != &Self::task_id(rule))
        {
            return Err("invalid_wait_state");
        }
        let webhook_token = match &rule.rule {
            catalog::AutomationRule::WebhookEvent { token, .. } => Some(token.clone()),
            _ => None,
        };
        if state.webhook_token.as_ref() != webhook_token.as_ref() {
            return Err("invalid_wait_state");
        }
        Ok(state)
    }
    pub(super) fn read_state(&self, rule: &WaitRule) -> Result<(u64, WaitState)> {
        let writer = self
            .authority
            .read_snapshot()
            .map_err(|_| "scope_unavailable")?;
        Self::read_state_locked(&writer, rule)
    }
    pub(super) fn state_cas_locked(
        writer: &mut Writer,
        rule: &WaitRule,
        revision: u64,
        state: &WaitState,
    ) -> Result<bool> {
        let (actual, current) = Self::read_state_locked(writer, rule)?;
        if actual != revision {
            return Ok(false);
        }
        if &current == state {
            return Ok(true);
        }
        writer
            .compare_and_set_setting(
                &Self::scope(&rule.principal),
                &Self::state_key(&rule.rule_ref),
                revision,
                &serde_json::to_string(state).map_err(|_| "store_unavailable")?,
                &utc_millis(now_ms()?)?,
            )
            .map_err(|_| "store_unavailable")
    }
    pub(super) fn authorized_rule(
        &self,
        identity: &ConnectionIdentity,
        rule_ref: &str,
        write: bool,
    ) -> Result<(WaitRule, Vec<Grant>)> {
        let principal = self.principal(identity)?;
        let rule = self
            .read_rule(principal, rule_ref)?
            .ok_or("rule_not_found")?;
        if cloud_wait_session(&rule.session_ref).is_some() {
            let source = self.registry.for_proof(identity, &rule.target, write)?;
            if source.instance != self.source.instance {
                return Err("session_binding_changed");
            }
            return Ok((rule, Vec::new()));
        }
        let session = SessionRef(rule.session_ref.clone());
        let grants = self.source.grants(identity, &session, write)?;
        let (address, generation) = self
            .authority
            .resolve_session_read(identity, &grants, &session, &self.source.instance)
            .map_err(|_| "session_unavailable")?;
        if address != rule.target.owner.address()
            || generation != rule.target.scope_generation
            || self.authority.generation != rule.target.authority_generation
        {
            return Err("session_binding_changed");
        }
        Ok((rule, grants))
    }
    pub(super) fn task_key(rule: &WaitRule) -> String {
        format!("wait-wake:{}", rule.rule_ref)
    }
    pub(super) fn task_id(rule: &WaitRule) -> String {
        format!(
            "mcp-delivery-task:{}",
            hex(&Sha256::digest(
                serde_json::to_vec(&(
                    "mcp-deliver-v1",
                    &rule.principal,
                    &rule.session_ref,
                    &Self::task_key(rule)
                ))
                .unwrap_or_default()
            ))
        )
    }
    pub(super) fn intent_state(&self, rule: &WaitRule) -> Result<Option<String>> {
        let writer = self
            .authority
            .read_snapshot()
            .map_err(|_| "scope_unavailable")?;
        Self::intent_state_locked(&writer, rule)
    }
    pub(super) fn intent_state_locked(writer: &Writer, rule: &WaitRule) -> Result<Option<String>> {
        writer.connection().query_row("SELECT state FROM intents WHERE task_id=?1 AND principal=?2 AND target=?3 AND request_key=?4",
            rusqlite::params![Self::task_id(rule),rule.principal,rule.session_ref,Self::task_key(rule)],|r|r.get(0))
            .optional().map_err(|_|"store_unavailable")
    }
    pub(super) fn snapshot(&self, rule: &WaitRule) -> Result<Value> {
        let (revision, state) = self.read_state(rule)?;
        let dependencies:Vec<_>=rule.dependencies.iter().map(|p|json!({"session_ref":p.session_ref,"owner":p.owner,
            "native_turn_id":p.native_turn.as_ref().map(|t|&t.turn_id),"captured_status":p.native_turn.as_ref().map(|t|&t.status),
            "authority_generation":p.authority_generation,"scope_generation":p.scope_generation,
            "wait_for_next":rule.next_dependencies.contains(&p.session_ref), "selected_turn_id":state.selected_turns.get(&p.session_ref).map(|t|&t.turn_id),
            "completion":state.completed_dependencies.get(&p.session_ref)})).collect();
        let mut owner = rule.target.owner.clone();
        if cloud_wait_session(&rule.session_ref).is_some() {
            owner.harness = "claude".into();
            owner.node_ref = "claude-web".into();
        }
        Ok(
            json!({"rule_ref":rule.rule_ref,"kind":rule.kind(),"session_ref":rule.session_ref,"owner":owner,
            "automatic_continuation":self.automatic_continuation.load(Ordering::Relaxed) || cloud_wait_session(&rule.session_ref).is_some(),
            "request_key":rule.request_key,"rule":rule.rule,"created_at":rule.created_at,
            "due_at":rule.due_unix_ms.map(utc_millis).transpose()?,"due_unix_ms":rule.due_unix_ms,
            "dependencies":dependencies,"revision":revision,"status":state.phase,"wait":state,
            "webhook_armed":state.webhook_token.is_some(),
            "baseline":rule.baseline,
            "delivery_status":self.intent_state(rule)?,"instruction":(state.phase != "failed").then_some("End the current turn; Herder owns this durable wait.")}),
        )
    }
}
