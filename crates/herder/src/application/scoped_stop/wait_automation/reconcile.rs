use super::*;

impl WaitAutomationApplication {
    pub(super) async fn reconcile_intent(
        &self,
        identity: &ConnectionIdentity,
        rule: &WaitRule,
        grants: Vec<Grant>,
        mut intent: String,
        revision: u64,
        mut state: WaitState,
    ) -> Result<Value> {
        if matches!(intent.as_str(), "admitted" | "unknown" | "dispatching") {
            let reconciler = self.reconciler.clone();
            let identity = identity.clone();
            let policy = self.policy.clone();
            let task = Self::task_id(rule);
            let _ = tokio::task::spawn_blocking(move || {
                reconciler.reconcile(identity, grants, task, Some(policy))
            })
            .await;
            intent = self.intent_state(rule)?.ok_or("delivery_intent_missing")?;
        }
        state.delivery_task = Some(Self::task_id(rule));
        if !state.wake_cancelled {
            state.apply_intent(rule, &intent)?;
            if matches!(state.phase.as_str(), "confirmed" | "rejected")
                && state.completed_at.is_none()
            {
                state.completed_at = Some(utc_millis(now_ms()?)?);
            }
        }
        self.persist_receipt(rule, revision, state).await?;
        self.snapshot(rule)
    }
    pub(super) async fn reconcile_rule(
        &self,
        identity: &ConnectionIdentity,
        rule: &WaitRule,
        capability: &tokio::sync::OnceCell<Result<bool>>,
    ) -> Result<Value> {
        let (_, grants) = self.authorized_rule(identity, &rule.rule_ref, false)?;
        let Some(_wake) = wake_lock(&self.authority, &rule.rule_ref)? else {
            return self.snapshot(rule);
        };
        self.ensure_state(rule)?;
        let (mut revision, mut state) = self.read_state(rule)?;
        if let Some(intent) = self.intent_state(rule)? {
            return self
                .reconcile_intent(identity, rule, grants, intent, revision, state)
                .await;
        }
        if state.settled() {
            return self.snapshot(rule);
        }
        if state.phase == "armed"
            && cloud_wait_session(&rule.session_ref).is_none()
            && !(*capability
                .get_or_init(|| self.refresh_automatic_continuation())
                .await)?
        {
            state.phase = "failed".into();
            state.detail = Some(CONTINUATION_UNSUPPORTED.into());
            state.completed_at = Some(utc_millis(now_ms()?)?);
            let _ = self.state_cas(rule, revision, &state)?;
            return self.snapshot(rule);
        }
        let migration = self
            .authority
            .migration_decision(
                &rule.target.owner.address().instance,
                Some(&rule.target.owner.native_session_id),
                Some(&rule.request_key),
            )
            .map_err(|_| "legacy_migration_unavailable")?;
        if migration.blocked {
            state.detail = Some(migration.reason.into());
            let _ = self.state_cas(rule, revision, &state)?;
            return self.snapshot(rule);
        }
        if recover(Wait::snapshot(rule, &state), None)? == "delivery_unknown" {
            state.phase = "delivery_unknown".into();
            state.detail = Some(
                "dispatch admission receipt unavailable; automatic resend is forbidden".into(),
            );
            let _ = self.state_cas(rule, revision, &state)?;
            return self.snapshot(rule);
        }
        if resume_after::expired(&rule.rule, now_ms()?)? {
            state.cancel("wait_expired");
            let _ = self.state_cas(rule, revision, &state)?;
            return self.snapshot(rule);
        }
        match self.validate_proofs(identity, rule) {
            Ok(locked) => drop(locked),
            Err(
                code @ ("human_stop_active"
                | "human_stop_generation_changed"
                | "session_binding_changed"),
            ) => {
                state.cancel(code);
                let _ = self.state_cas(rule, revision, &state)?;
                return self.snapshot(rule);
            }
            Err(code) => return Err(code),
        }
        let external_evidence = self.external_condition(identity, rule).await?;
        if rule.due_unix_ms.is_some() {
            if !self.timer_ready(rule, revision, &mut state).await? {
                return self.snapshot(rule);
            }
        } else if rule.kind() == "session_completion" {
            let mut detail = None;
            for proof in &rule.dependencies {
                if state
                    .completed_dependencies
                    .contains_key(&proof.session_ref)
                {
                    continue;
                }
                let source = self.registry.for_proof(identity, proof, false)?;
                let mut selected = proof.clone();
                let next = rule.next_dependencies.contains(&proof.session_ref);
                // The successor of a finished baseline is selected once and
                // pinned, so a restart keeps waiting for the same turn.
                let successor = if next {
                    match state.selected_turns.get(&proof.session_ref) {
                        Some(pinned) => {
                            selected.native_turn = Some(pinned.clone());
                            None
                        }
                        None => proof.native_turn.as_ref().map(|t| t.turn_id.as_str()),
                    }
                } else {
                    None
                };
                let waiting = if next {
                    "waiting for next native turn"
                } else {
                    "waiting for the registered turn to complete"
                };
                match source.read_turn(&selected, successor).await {
                    Ok(Some(turn)) => {
                        if successor.is_some()
                            && resume_after::matches_dependency(
                                selected.native_turn.as_ref().map(|t| t.turn_id.as_str()),
                                true,
                                &turn.turn_id,
                            )
                        {
                            state
                                .selected_turns
                                .insert(proof.session_ref.clone(), turn.clone());
                        }
                        // A finished baseline is the baseline of the next turn,
                        // never proof that this wait already fired.
                        if wait_sources::completion_turn_matches(
                            selected.native_turn.as_ref(),
                            &turn,
                        ) {
                            state
                                .completed_dependencies
                                .insert(proof.session_ref.clone(), turn);
                        } else {
                            detail = Some(waiting.into());
                        }
                    }
                    Ok(None) => detail = Some(waiting.into()),
                    Err(code) => detail = Some(code.into()),
                }
            }
            state.detail = detail;
            if !self.state_cas(rule, revision, &state)? {
                return self.snapshot(rule);
            }
            (revision, state) = self.read_state(rule)?;
            if !Wait::snapshot(rule, &state).ready(0) {
                return self.snapshot(rule);
            }
        }
        if resume_after::expired(&rule.rule, now_ms()?)? {
            state.cancel("wait_expired");
            let _ = self.state_cas(rule, revision, &state)?;
            return self.snapshot(rule);
        }
        if let Some(evidence) = external_evidence {
            state.begin_dispatch()?;
            if !self.state_cas(rule, revision, &state)? {
                return self.snapshot(rule);
            }
            let (_revision, state) = self.read_state(rule)?;
            let mut evidence = evidence;
            evidence["rule_ref"] = json!(rule.rule_ref);
            evidence["dependencies"] = json!(state.completed_dependencies);
            let message = format!(
                "{}\n\nHerder completion evidence:\n{}",
                state.wake_message.as_deref().unwrap_or(rule.message()),
                serde_json::to_string(&evidence).map_err(|_| "store_unavailable")?
            );
            let result = self
                .deliver
                .call(
                    identity,
                    catalog::Request::Deliver(catalog::Deliver::Session {
                        settings: None,
                        attachments: None,
                        session_ref: rule.session_ref.clone(),
                        message,
                        mode: self.delivery_mode.clone(),
                        request_key: Self::task_key(rule),
                        sender: None,
                        expected_turn: None,
                    }),
                )
                .await;
            let (revision, mut state) = self.read_state(rule)?;
            if let Some(intent) = self.intent_state(rule)? {
                state.delivery_task = Some(Self::task_id(rule));
                state.apply_intent(rule, &intent)?;
            } else if !state.wake_cancelled {
                let none = result
                    .as_ref()
                    .and_then(|r| r.structured_content.as_ref())
                    .and_then(|v| v.get("effect"))
                    == Some(&json!("none"));
                state.missing_intent(none);
            }
            if matches!(state.phase.as_str(), "confirmed" | "rejected")
                && state.completed_at.is_none()
            {
                state.completed_at = Some(utc_millis(now_ms()?)?);
            }
            let _ = self.state_cas(rule, revision, &state)?;
            return self.snapshot(rule);
        }
        // Every acquisition uses the nonblocking pinned gate primitive. A
        // competing multi-source admission therefore defers, never waits while
        // holding another gate. Recheck every source under its canonical gate. Foreign dependency
        // gates stay held through bounded native handoff; the ordinary deliver
        // gate serializes the parent and same-authority dependencies with stop.
        let mut locked = match self.validate_proofs(identity, rule) {
            Ok(v) => v,
            Err(
                code @ ("human_stop_active"
                | "human_stop_generation_changed"
                | "session_binding_changed"),
            ) => {
                state.cancel(code);
                let _ = self.state_cas(rule, revision, &state)?;
                return self.snapshot(rule);
            }
            Err(code) => return Err(code),
        };
        state.begin_dispatch()?;
        if !Self::state_cas_locked(
            &mut wait_sources::locked_for(&mut locked, &rule.target)?.writer,
            rule,
            revision,
            &state,
        )? {
            drop(locked);
            return self.snapshot(rule);
        }
        let mut dependency_guards = Vec::new();
        for held in locked {
            let parent = held.source.authority.db == self.authority.db
                && held.source.authority.generation == self.authority.generation;
            drop(held.writer);
            if parent {
                drop(held.guard)
            } else {
                dependency_guards.push(held.guard)
            }
        }
        let evidence = json!({"kind":rule.kind(),"rule_ref":rule.rule_ref,"due_at":rule.due_unix_ms.map(utc_millis).transpose()?,
            "dependencies":state.completed_dependencies});
        let message = format!(
            "{}\n\nHerder completion evidence:\n{}",
            state.wake_message.as_deref().unwrap_or(rule.message()),
            serde_json::to_string(&evidence).map_err(|_| "store_unavailable")?
        );
        if let Some(session) = cloud_wait_session(&rule.session_ref) {
            let session = session.to_owned();
            let key = Self::task_key(rule);
            let result = tokio::task::spawn_blocking(move || {
                ClaudeWebParent {
                    session_id: &session,
                    sender: &CloudCallbackSender::default(),
                }
                .send_message(
                    &format!("[herder callback] outcome=completed: {message}"),
                    &key,
                )
            })
            .await;
            drop(dependency_guards);
            let (revision, mut state) = self.read_state(rule)?;
            match result {
                Ok(Ok(_receipt)) => {
                    state.phase = "confirmed".into();
                    state.completed_at = Some(utc_millis(now_ms()?)?);
                }
                Ok(Err(error)) => {
                    state.phase = cloud_failure_phase(&error).into();
                    state.detail = Some(error.code.into());
                }
                Err(_) => {
                    state.phase = "delivery_unknown".into();
                    state.detail = Some("cloud_send_unconfirmed".into());
                }
            }
            let _ = self.state_cas(rule, revision, &state)?;
            return self.snapshot(rule);
        }
        let result = self
            .deliver
            .call(
                identity,
                catalog::Request::Deliver(catalog::Deliver::Session {
                    settings: None,
                    attachments: None,
                    session_ref: rule.session_ref.clone(),
                    message,
                    mode: self.delivery_mode.clone(),
                    request_key: Self::task_key(rule),
                    sender: None,
                    expected_turn: None,
                }),
            )
            .await;
        drop(dependency_guards);
        let (revision, mut state) = self.read_state(rule)?;
        if let Some(intent) = self.intent_state(rule)? {
            state.delivery_task = Some(Self::task_id(rule));
            state.apply_intent(rule, &intent)?;
        } else if !state.wake_cancelled {
            let none = result
                .as_ref()
                .and_then(|r| r.structured_content.as_ref())
                .and_then(|v| v.get("effect"))
                == Some(&json!("none"));
            state.missing_intent(none);
        }
        if matches!(state.phase.as_str(), "confirmed" | "rejected") && state.completed_at.is_none()
        {
            state.completed_at = Some(utc_millis(now_ms()?)?);
        }
        let _ = self.state_cas(rule, revision, &state)?;
        self.snapshot(rule)
    }
}
